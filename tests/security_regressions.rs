//! Static regressions for browser-side security invariants that are not
//! reachable from the Rust unit tests.

#[test]
fn module_icons_are_escaped_and_peer_metadata_is_validated() {
    let dashboard = include_str!("../web/js/dashboard.js");
    assert!(dashboard.contains("function safeModuleIcon"));
    assert!(dashboard.contains("function moduleIconUrl"));
    assert!(dashboard.contains("esc(moduleIconUrl(module))"));
    assert!(!dashboard.contains("${moduleSurfaceUrl(module, module.icon)}"));
    assert!(dashboard.contains("MODULE_ICON_EXTENSIONS"));
}

#[test]
fn module_frames_require_a_document_nonce() {
    let shell = include_str!("../web/js/frames.js");
    let sdk = include_str!("../src/assets/sdk.js");
    assert!(shell.contains("__orqella_frame"));
    assert!(shell.contains("frameNonceMatches"));
    assert!(shell.contains("state.readyFrames"));
    assert!(sdk.contains("__orqella_frame"));
    assert!(sdk.contains("nonce: frameNonce"));
    assert!(shell.contains("__orqella_ws"));
    assert!(sdk.contains("__orqella_ws"));
    assert!(sdk.contains("NativeWebSocket"));
}

#[test]
fn support_bundle_redaction_is_callable_without_live_modules() {
    let source = include_str!("../src/backup.rs");
    assert!(source.contains("redact_url_userinfo"));
    assert!(source.contains("redacted.agent.args"));
}

#[test]
fn unsandboxed_sidecars_warn_in_the_backend_permission() {
    let shell = include_str!("../web/app.js");
    let page = include_str!("../web/index.html");
    let source = include_str!("../src/http/modules.rs");
    assert!(shell.contains("permission-warning"));
    assert!(shell.contains("This sidecar runs unsandboxed"));
    assert!(shell.contains("sandbox_acknowledged"));
    assert!(!page.contains("permissionSandboxAck"));
    assert!(source.contains("sandbox_acknowledged"));
}

#[test]
fn agent_does_not_inherit_the_daemon_environment() {
    let source = include_str!("../src/agent.rs");
    assert!(source.contains(".env_clear()"));
    assert!(source.contains(".envs(agent.resolved_env())"));
    assert!(!source.contains("std::env::vars()"));
}

#[test]
fn browser_session_copy_is_tailscale_native_and_reports_the_denial() {
    let shell = include_str!("../web/app.js");
    let session = include_str!("../web/js/session.js");
    let api = include_str!("../web/js/api.js");
    for source in [shell, session, api] {
        assert!(!source.contains("sign in with Link"));
        assert!(!source.contains("Orqella Link"));
    }
    assert!(include_str!("../web/index.html").contains("/assets/js/session.js"));
    assert!(shell.contains("window.OrqellaSession("));
    assert!(session.contains("browser_control_disabled"));
    assert!(session.contains("identity_not_allowed"));
    assert!(api.contains("__orqellaSessionError"));
}

#[test]
fn browser_surfaces_send_a_csp_and_do_not_relax_frames() {
    let shell = include_str!("../src/http/shell.rs");
    assert!(shell.contains("CONTENT_SECURITY_POLICY"));
    assert!(shell.contains("X_CONTENT_TYPE_OPTIONS"));
    assert!(shell.contains("frame-ancestors 'self'"));
    let module_sw = include_str!("../web-client/module-sw.js");
    assert!(!module_sw.contains("allow-same-origin"));
    assert!(module_sw.contains("frame-ancestors 'self'"));
}
