//! Built-in work-view entry. Static presentation carries no authority; the
//! session and module endpoints still verify every read and operation.
use super::*;
pub(super) mod entries;

fn recovery_owner(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let lease = state.session_grant(cookie_value(headers, "orqella_session")?)?;
    recovery_identity(state, &lease)
}

pub(in crate::http) fn recovery_identity(
    state: &AppState,
    lease: &crate::pairing::AccessLease,
) -> Option<String> {
    use sha2::{Digest, Sha256};
    if !lease.valid() {
        return None;
    }
    let principal = match lease {
        crate::pairing::AccessLease::Scoped { approval, .. } => approval.scope().owner.principal,
        _ => state.session_principal(lease.id())?,
    };
    let config = state.config();
    Some(hex::encode(
        Sha256::new()
            .chain_update(b"orqella.view-recovery.owner.v1\0")
            .chain_update(config.peer_token().as_bytes())
            .chain_update(principal)
            .chain_update(config.machine_id.as_bytes())
            .finalize(),
    ))
}

pub(super) async fn recovery_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let Some(owner) = recovery_owner(&state, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "owner": owner })),
    )
        .into_response()
}

pub(super) async fn sign_out(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(lease) =
        cookie_value(&headers, "orqella_session").and_then(|token| state.session_grant(token))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    state.end_session(lease.id());
    let mut response = Json(json!({ "ok": true })).into_response();
    let cookie = format!(
        "orqella_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0{}",
        if request_is_https(&headers) {
            "; Secure"
        } else {
            ""
        }
    );
    response
        .headers_mut()
        .insert(header::SET_COOKIE, cookie.parse().expect("constant cookie"));
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(super) async fn entry(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !state.config().server.dashboard {
        return StatusCode::NOT_FOUND.into_response();
    }
    shell::document(
        &state,
        &headers,
        crate::shells::ShellPage {
            html: include_str!("../../surface-host/index.html").into(),
            descriptor: json!({
                "product": null,
                "api_min": crate::shells::API_MIN,
                "api_max": crate::shells::API_VERSION,
            }),
            revision: None,
            version: env!("CARGO_PKG_VERSION").into(),
            source: crate::shells::ShellSource::Embedded,
            generation: None,
            installation: "surfacehost".into(),
        },
    )
}

pub(super) async fn asset(Path(file): Path<String>) -> Response {
    let source = match file.as_str() {
        "host.js" => include_str!("../../surface-host/host.js"),
        "scoped-adapter.js" => include_str!("../../surface-host/scoped-adapter.js"),
        "scoped-host.js" => include_str!("../../surface-host/scoped-host.js"),
        "board.js" => include_str!("../../surface-host/board.js"),
        "app.js" => include_str!("../../surface-host/app.js"),
        "services.js" => include_str!("../../surface-host/services.js"),
        "instance-tabs.js" => include_str!("../../surface-host/instance-tabs.js"),
        "recovery.js" => include_str!("../../surface-host/recovery.js"),
        "recovery-store.js" => include_str!("../../shell-kit/recovery-store.js"),
        "apps.js" => include_str!("../../shell-kit/apps.js"),
        "workspace.js" => include_str!("../../shell-kit/workspace.js"),
        "destinations.js" => include_str!("../../shell-kit/destinations.js"),
        "kit.js" => include_str!("../../shell-kit/kit.js"),
        "surfaces.js" => include_str!("../../shell-kit/surfaces.js"),
        "origins.js" => include_str!("../../shell-kit/origins.js"),
        "broker.js" => include_str!("../../shell-kit/broker.js"),
        "recording.js" => include_str!("../../shell-kit/recording.js"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    shell_control::js(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn recovery_owner_is_stable_for_a_principal_and_signout_ends_the_session() {
        let root = tempfile::tempdir().unwrap();
        let state = AppState::new(Paths::from_root(root.path()).unwrap(), Config::default())
            .await
            .unwrap();
        let headers = |token: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                header::COOKIE,
                format!("orqella_session={token}").parse().unwrap(),
            );
            headers
        };
        let first = state.issue_serve_session("alice@example.test");
        let same = state.issue_serve_session("Alice@example.test");
        let other = state.issue_serve_session("bob@example.test");
        let local = state.issue_session(None);
        let owner = recovery_owner(&state, &headers(&first)).unwrap();
        assert_eq!(Some(owner.clone()), recovery_owner(&state, &headers(&same)));
        assert_ne!(
            Some(owner.clone()),
            recovery_owner(&state, &headers(&other))
        );
        assert_ne!(Some(owner), recovery_owner(&state, &headers(&local)));
        assert!(recovery_owner(&state, &HeaderMap::new()).is_none());
        let response = sign_out(State(state.clone()), headers(&first)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!state.session_valid(&first));
        assert!(state.session_valid(&same));
        assert!(recovery_owner(&state, &headers(&first)).is_none());
    }
}
