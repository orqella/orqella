use super::build::rewrite_open_node;
use super::module_pages::module_asset_allowed;
use super::peer_routes::constant_time_eq;
use super::updates::update_target_block;
use super::*;
use axum::http::HeaderValue;

#[cfg(all(feature = "private-route", target_os = "linux"))]
mod checked_apps;
#[cfg(target_os = "linux")]
pub(super) mod peer_wss;

#[test]
fn documented_api_audiences_and_headers_match_the_router_guard() {
    for line in include_str!("../../contracts/shell/routes.txt").lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<_> = line.split_whitespace().collect();
        let [verb, path, _, audience, _, _] = fields[..] else {
            panic!("invalid operation: {line}")
        };
        if !path.starts_with("/api/") {
            continue;
        }
        let method = Method::from_bytes(verb.as_bytes()).unwrap();
        let peer = audience.starts_with("peer");
        assert_eq!(path.starts_with("/api/v1/peer/"), peer, "{line}");
        assert_eq!(
            privileged_api_path(path),
            matches!(
                audience,
                "shell" | "shell+" | "management" | "admin" | "privateGateway"
            ),
            "{line}"
        );
        assert_eq!(
            audience == "privateGateway",
            method == Method::POST && path == "/api/v1/apps/target",
            "{line}"
        );
        assert_eq!(
            audience == "admin",
            method == Method::POST
                && matches!(
                    path,
                    "/api/v1/trusted-keys"
                        | "/api/v1/private/stage"
                        | "/api/v1/private/mailbox-keys"
                        | "/api/v1/private/discovery"
                        | "/api/v1/private/relay"
                ),
            "{line}"
        );
        let marker = audience.ends_with('+') || (method != Method::GET && !peer);
        assert_eq!(requires_marker(&method, path), marker, "{line}");
        if method == Method::GET {
            assert_eq!(requires_marker(&Method::HEAD, path), marker, "{line}");
        }
    }
}

fn config() -> Config {
    let mut config = Config::default();
    config.proxy.push(crate::config::ProxyConfig {
        id: "demo".into(),
        title: "Demo".into(),
        base_url: "http://127.0.0.1:49374".into(),
        host: Some("demo.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    });
    config
}

#[test]
fn mcp_bridge_routes_require_a_privileged_session() {
    assert!(privileged_api_path("/api/v1/mcp/tools"));
    assert!(privileged_api_path("/api/v1/mcp/module-tools/demo/status"));
    assert!(privileged_api_path("/api/v1/modules"));
}

#[test]
fn accepts_loopback_and_canonical_hosts() {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:9477"));
    assert!(host_allowed(&headers, &config(), "/"));
    headers.insert(header::HOST, HeaderValue::from_static("127.0.0.5:9477"));
    assert!(host_allowed(&headers, &config(), "/"));
    headers.insert(
        header::HOST,
        HeaderValue::from_static("orqella.localhost:9477"),
    );
    assert!(host_allowed(&headers, &config(), "/"));
    headers.insert(
        header::HOST,
        HeaderValue::from_static("demo.orqella.localhost:9477"),
    );
    assert!(host_allowed(&headers, &config(), "/"));
    headers.insert(header::HOST, HeaderValue::from_static("evil.example:9477"));
    assert!(!host_allowed(&headers, &config(), "/"));
    headers.remove(header::HOST);
    assert!(!host_allowed(&headers, &config(), "/"));
}

#[test]
fn module_origin_hosts_only_serve_the_generic_bootstrap() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HOST,
        HeaderValue::from_static("m-0123456789abcdef.modules.orqella.localhost:9477"),
    );
    for path in [
        "/module-bootstrap.html",
        "/module-bootstrap.js",
        "/module-sw.js",
        "/module-bridge.js",
    ] {
        assert!(host_allowed(&headers, &config(), path), "{path}");
    }
    for path in ["/", "/api/v1/info", "/m/demo/", "/assets/theme.css"] {
        assert!(!host_allowed(&headers, &config(), path), "{path}");
    }
    headers.insert(
        header::HOST,
        HeaderValue::from_static("demo.modules.orqella.localhost:9477"),
    );
    assert!(!host_allowed(&headers, &config(), "/module-bootstrap.html"));
}

#[test]
fn accepts_the_explicit_bind_address_as_a_host() {
    let mut config = config();
    config.server.bind = "192.168.1.5".into();
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("192.168.1.5:9477"));
    assert!(host_allowed(&headers, &config, "/"));
    headers.insert(header::HOST, HeaderValue::from_static("192.168.1.6:9477"));
    assert!(!host_allowed(&headers, &config, "/"));
}

#[test]
fn accepts_ipv6_loopback_host() {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, HeaderValue::from_static("[::1]:9477"));
    assert!(host_allowed(&headers, &config(), "/"));
    headers.insert(header::HOST, HeaderValue::from_static("[::1]garbage"));
    assert!(!host_allowed(&headers, &config(), "/"));
}

#[test]
fn module_data_and_private_files_are_not_assets() {
    assert!(!module_asset_allowed("data/config.toml"));
    assert!(!module_asset_allowed("Data/config.toml"));
    assert!(!module_asset_allowed("data\\config.toml"));
    assert!(!module_asset_allowed("data/models/model.bin"));
    assert!(!module_asset_allowed("ui/.hidden"));
    assert!(!module_asset_allowed("module.toml"));
    assert!(!module_asset_allowed("backend/data/catalog.json"));
    assert!(module_asset_allowed("ui/index.html"));
}

#[test]
fn maps_remote_mount_hosts_without_a_local_mount() {
    let mut config = config();
    config.peers.push(crate::config::PeerConfig {
        id: "route-laptop".into(),
        machine_id: "machine-laptop".into(),
        name: "Laptop".into(),
        transport: crate::config::PeerTransport::Direct,
        url: Some("http://127.0.0.1:9478".into()),
        token: "test".into(),
        priority: 100,
        tailnet_node_id: String::new(),
    });
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HOST,
        HeaderValue::from_static("opencode.machine-laptop.orqella.localhost:9477"),
    );
    assert_eq!(
        app_route_for_host(&headers, &config),
        Some(("opencode".to_string(), Some("machine-laptop".to_string())))
    );
}

#[test]
fn maps_mount_hosts_to_proxy_mounts() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HOST,
        HeaderValue::from_static("demo.orqella.localhost:9477"),
    );
    assert_eq!(app_route_for_host(&headers, &config()).unwrap().0, "demo");
    headers.insert(
        header::HOST,
        HeaderValue::from_static("orqella.localhost:9477"),
    );
    assert!(app_route_for_host(&headers, &config()).is_none());
}

#[test]
fn module_paths_allow_opaque_origins() {
    assert!(module_sandbox_path("/m/terminal/ws/terminal"));
    assert!(module_sandbox_path("/n/laptop/m/terminal/ws/terminal"));
    assert!(module_sandbox_path("/m/vm-lab/ui/console.js"));
    assert!(module_sandbox_path("/assets/theme.css"));
    assert!(module_sandbox_path("/assets/module.css"));
    assert!(!module_sandbox_path("/n/laptop/p/opencode/m/not-a-module"));
    assert!(!module_sandbox_path("/api/v1/modules/terminal/rpc"));
}

#[test]
fn remote_module_assets_do_not_require_the_shell_session() {
    for path in [
        "/m/files/",
        "/m/files/ui/index.html",
        "/n/laptop/m/files/ui/index.html",
        "/n/laptop/m/files",
        "/n/laptop/m/files/",
        "/n/laptop/m/files/overview",
        "/n/laptop/m/files/settings",
    ] {
        assert!(module_document_path(path), "{path} is a module document");
    }
    for path in [
        "/n/laptop/m/files/ui/app.js",
        "/n/laptop/m/files/app.css",
        "/n/laptop/m/files/asset/ui/app.js",
        "/n/laptop/m/files/ws/stream",
        "/n/laptop/m/files/media/token/video.mp4",
        "/n/laptop/p/opencode/",
        "/m/files/ui/app.js",
    ] {
        assert!(
            !module_document_path(path),
            "{path} is not a module document"
        );
    }
}

#[test]
fn module_websockets_are_limited_to_shell_and_opaque_origins() {
    assert!(module_websocket_path("/m/terminal/ws/terminal"));
    assert!(module_websocket_path("/n/laptop/m/terminal/ws/terminal"));
    assert!(!module_websocket_path("/p/opencode/ws"));
    assert!(!module_websocket_path("/n/laptop/p/opencode/ws"));
    assert!(shell_origin("http://orqella.localhost:9477", &config()));
    assert!(shell_origin("http://127.0.0.1:9477", &config()));
    assert!(shell_origin("http://127.0.0.5:9477", &config()));
    assert!(!shell_origin(
        "http://opencode.orqella.localhost:9477",
        &config()
    ));
}

#[test]
fn peer_tokens_compare_without_early_exit() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"ab"));
}

#[test]
fn origins_are_allowlisted() {
    assert!(origin_allowed("http://127.0.0.1:9477", &config()));
    assert!(origin_allowed("http://127.0.0.5:9477", &config()));
    assert!(origin_allowed("http://[::1]:9477", &config()));
    assert!(shell_origin("http://[::1]:9477", &config()));
    assert!(origin_allowed(
        "http://demo.orqella.localhost:9477",
        &config()
    ));
    assert!(origin_allowed(
        "http://DEMO.ORQELLA.LOCALHOST:9477",
        &config()
    ));
    assert!(!origin_allowed("https://example.com", &config()));
}

#[test]
fn update_targets_only_available_releases() {
    let up_to_date = json!({ "ok": true, "available": false });
    assert_eq!(
        update_target_block(&up_to_date),
        Some(("skipped", "up to date".to_string()))
    );

    let outdated = json!({ "ok": true, "available": true });
    assert_eq!(update_target_block(&outdated).unwrap().0, "blocked");

    let unavailable = json!({ "ok": false, "error": "no daemon release found" });
    assert_eq!(
        update_target_block(&unavailable),
        Some(("blocked", "no daemon release found".to_string()))
    );

    let peer = json!({
        "ok": true,
        "result": { "ok": true, "available": true, "signed": true, "review": "a".repeat(64) }
    });
    assert!(update_target_block(&peer).is_none());
}

#[test]
fn viewer_paths_expand_session_and_root() {
    assert_eq!(
        expand_viewer_path("/?session={session}", "id&other=/test", None),
        "/?session=id%26other%3D%2Ftest"
    );
    assert_eq!(
        expand_viewer_path(
            "/?harness=codex&session={session}&cwd={root}",
            "thread-1",
            Some("/home/me/My Project")
        ),
        "/?harness=codex&session=thread-1&cwd=%2Fhome%2Fme%2FMy+Project"
    );
    assert_eq!(
        expand_viewer_path("/?session={session_id}&cwd={root}", "ses_1", None),
        "/?session=ses_1&cwd="
    );
}

#[test]
fn remote_build_open_payloads_target_the_peer() {
    let mut module = json!({
        "open": { "module": "opencode", "node": "local", "path": "/?session=ses_1" }
    });
    rewrite_open_node(&mut module, "peer-a");
    assert_eq!(module["open"]["node"], "peer-a");

    let mut app = json!({
        "open": { "app": { "mount": "opencode", "node": "local", "path": "/session/ses_1" } }
    });
    rewrite_open_node(&mut app, "peer-a");
    assert_eq!(app["open"]["app"]["node"], "peer-a");

    let mut external = json!({
        "open": { "external": true, "url": "https://example.com/ses_1" }
    });
    rewrite_open_node(&mut external, "peer-a");
    assert!(external["open"].get("node").is_none());
}

#[test]
fn api_requires_a_session_except_for_independently_authenticated_routes() {
    for path in [
        "/api/v1/nodes/local/modules/install",
        "/api/v1/nodes/peer-a/modules/install",
        "/api/v1/modules/install",
        "/api/v1/nodes/peer-a/modules/demo/enable",
        "/api/v1/nodes/peer-a/modules/demo/permissions",
        "/api/v1/nodes/peer-a/modules/demo/sidecar/restart",
        "/api/v1/nodes/peer-a/modules/demo",
        "/api/v1/nodes/local/module-index",
        "/api/v1/pairing/start",
        "/api/v1/peers",
    ] {
        assert!(privileged_api_path(path), "{path}");
    }
    for path in [
        "/api/v1/peer/info",
        "/api/v1/pairing/claim",
        "/api/v1/pairing/native/start",
        "/healthz",
    ] {
        assert!(!privileged_api_path(path), "{path}");
    }
}
