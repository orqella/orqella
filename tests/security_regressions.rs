//! Core-only invariants. Document-channel behavior lives in the SDK and
//! packaged conformance suites; product UI belongs to that product's tests.

#[test]
fn agent_does_not_inherit_the_daemon_environment() {
    let source = include_str!("../src/agent.rs");
    assert!(source.contains(".env_clear()"));
    assert!(source.contains(".envs(agent.resolved_env())"));
    assert!(!source.contains("std::env::vars()"));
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
