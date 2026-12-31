use super::*;
use tower::ServiceExt;

async fn json_body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn fixture() -> (tempfile::TempDir, Arc<AppState>, HeaderMap) {
    let root = tempfile::tempdir().unwrap();
    let state = AppState::new(
        Paths::from_root(root.path()).unwrap(),
        Config {
            machine_id: "studio".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let source = root.path().join("source");
    std::fs::create_dir(&source).unwrap();
    std::fs::write(
        source.join("module.toml"),
        r#"
schema = 1
id = "probe"
name = "Probe"
version = "1.0.0"
entry = "index.html"
permissions = ["storage"]
"#,
    )
    .unwrap();
    std::fs::write(source.join("index.html"), "<p>Approved module</p>").unwrap();
    state.modules.install_from_path(&source).unwrap();
    let token = state.issue_session(None);
    let lease = state.session_grant(&token).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "orqella.localhost:9477".parse().unwrap());
    headers.insert(
        header::COOKIE,
        format!("orqella_session={token}").parse().unwrap(),
    );
    headers.insert("x-orqella", "1".parse().unwrap());
    headers.insert(
        "x-orqella-session-revision",
        shell::session_revision(&state, &lease).parse().unwrap(),
    );
    (root, state, headers)
}

async fn request(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    method: Method,
    path: &str,
    body: Value,
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_string()))
        .unwrap();
    *request.headers_mut() = headers.clone();
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    crate::http::router(state.clone())
        .oneshot(request)
        .await
        .unwrap()
}

async fn enroll(state: &Arc<AppState>, headers: &HeaderMap) -> (Receipt, String) {
    let response = request(
        state,
        headers,
        Method::POST,
        "/api/v1/views/approvals/review",
        json!({
            "machine": "studio", "module": "probe", "device": uuid::Uuid::new_v4(),
            "action": uuid::Uuid::new_v4(), "label": "Test editor",
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let review = json_body(response).await;
    let credential = ApprovalStore::new_credential();
    let body = json!({ "review": review["review"], "credential": credential });
    let response = request(
        state,
        headers,
        Method::POST,
        "/api/v1/views/approvals/commit",
        body.clone(),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let receipt: Receipt =
        serde_json::from_value(json_body(response).await["receipt"].clone()).unwrap();
    let response = request(
        state,
        headers,
        Method::POST,
        "/api/v1/views/approvals/commit",
        body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await["receipt"], json!(receipt));
    (receipt, credential)
}

fn owner_headers(state: &AppState) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::HOST, "orqella.localhost:9477".parse().unwrap());
    headers.insert("x-orqella", "1".parse().unwrap());
    headers.insert(
        "x-orqella-bootstrap",
        state.bootstrap_token.parse().unwrap(),
    );
    headers
}

async fn page(state: &Arc<AppState>, grant: Value) -> HeaderMap {
    let host = url::Url::parse(grant["origin"].as_str().unwrap())
        .unwrap()
        .host_str()
        .unwrap()
        .to_owned();
    let mut headers = owner_headers(state);
    headers.remove("x-orqella-bootstrap");
    headers.insert("x-orqella-page-host", host.parse().unwrap());
    let response = request(
        state,
        &headers,
        Method::GET,
        &format!("/?__orqella_access={}", grant["code"].as_str().unwrap()),
        Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let response = request(
        state,
        &headers,
        Method::GET,
        "/__orqella/session",
        Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let revision = json_body(response).await["session_revision"]
        .as_str()
        .unwrap()
        .to_owned();
    headers.insert("x-orqella-session-revision", revision.parse().unwrap());
    headers
}

#[tokio::test]
async fn explicit_review_renews_after_home_closes_and_routes_only_the_reviewed_module() {
    let (_root, state, headers) = fixture().await;
    let (receipt, credential) = enroll(&state, &headers).await;
    let original = session(&state, &headers).unwrap();
    state.end_session(original.id());
    let renewal = json!({ "receipt": receipt, "credential": credential });
    let response = request(
        &state,
        &owner_headers(&state),
        Method::POST,
        "/__orqella/approvals/v1/renew",
        renewal,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let page_headers = page(&state, json_body(response).await).await;
    let response = request(
        &state,
        &page_headers,
        Method::GET,
        "/api/v1/nodes/local/modules",
        Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let modules = json_body(response).await;
    assert_eq!(modules.as_array().unwrap().len(), 1);
    assert_eq!(modules[0]["id"], "probe");
    let response = request(
        &state,
        &page_headers,
        Method::POST,
        "/api/v1/nodes/local/modules/probe/rpc",
        json!({
            "method": "storage.set", "params": { "key": "draft", "value": "kept" },
            "instance_id": modules[0]["instance_id"], "grant_ids": modules[0]["grant_ids"],
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = request(&state, &page_headers, Method::GET, "/m/probe/", Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    for path in [
        "/api/v1/dashboards",
        "/api/v1/views/approvals",
        "/api/v1/modules",
        "/m/other/",
    ] {
        assert_ne!(
            request(&state, &page_headers, Method::GET, path, Value::Null)
                .await
                .status(),
            StatusCode::OK,
            "{path}"
        );
    }
    let token = state.issue_session(None);
    let mut owner = headers;
    let lease = state.session_grant(&token).unwrap();
    owner.insert(
        header::COOKIE,
        format!("orqella_session={token}").parse().unwrap(),
    );
    owner.insert(
        "x-orqella-session-revision",
        shell::session_revision(&state, &lease).parse().unwrap(),
    );
    let response = request(
        &state,
        &owner,
        Method::POST,
        "/api/v1/views/approvals/revoke",
        json!(receipt),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(
        request(&state, &page_headers, Method::GET, "/m/probe/", Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    let response = request(
        &state,
        &owner_headers(&state),
        Method::POST,
        "/__orqella/approvals/v1/renew",
        json!({ "receipt": receipt, "credential": credential }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn restart_reconstructs_current_instances_without_a_dashboard_session() {
    let (root, state, headers) = fixture().await;
    let (receipt, credential) = enroll(&state, &headers).await;
    let previous = state.modules.get("probe").unwrap().grant_id("").unwrap();
    let config = (*state.config()).clone();
    drop(state);
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
        .await
        .unwrap();
    assert_ne!(
        state.modules.get("probe").unwrap().grant_id("").unwrap(),
        previous
    );
    let response = request(
        &state,
        &owner_headers(&state),
        Method::POST,
        "/__orqella/approvals/v1/renew",
        json!({ "receipt": receipt, "credential": credential }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let headers = page(&state, json_body(response).await).await;
    let response = request(
        &state,
        &headers,
        Method::GET,
        "/api/v1/nodes/local/modules",
        Value::Null,
    )
    .await;
    let modules = json_body(response).await;
    assert_eq!(
        modules[0]["instance_id"],
        state
            .modules
            .get("probe")
            .unwrap()
            .grant_id("")
            .unwrap()
            .to_string()
    );
}

#[tokio::test]
async fn review_rechecks_content_and_renewal_requires_independent_proof_and_marker() {
    let (_root, state, headers) = fixture().await;
    let (receipt, credential) = enroll(&state, &headers).await;
    let body = json!({ "receipt": receipt, "credential": credential });
    let mut no_proof = owner_headers(&state);
    no_proof.remove("x-orqella-bootstrap");
    assert_eq!(
        request(
            &state,
            &no_proof,
            Method::POST,
            "/__orqella/approvals/v1/renew",
            body.clone()
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let mut no_marker = owner_headers(&state);
    no_marker.remove("x-orqella");
    assert_eq!(
        request(
            &state,
            &no_marker,
            Method::POST,
            "/__orqella/approvals/v1/renew",
            body.clone()
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        &state,
        &headers,
        Method::POST,
        "/api/v1/views/approvals/review",
        json!({
            "machine": "studio", "module": "probe", "device": uuid::Uuid::new_v4(),
            "action": uuid::Uuid::new_v4(), "label": "Changed editor",
        }),
    )
    .await;
    let review = json_body(response).await;
    let module = state.modules.get("probe").unwrap();
    std::fs::write(module.root.join("index.html"), "<p>Changed</p>").unwrap();
    let response = request(
        &state,
        &headers,
        Method::POST,
        "/api/v1/views/approvals/commit",
        json!({ "review": review["review"], "credential": ApprovalStore::new_credential() }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        request(
            &state,
            &owner_headers(&state),
            Method::POST,
            "/__orqella/approvals/v1/renew",
            body
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(state.approvals.as_ref().unwrap().list().unwrap().len(), 1);
}

#[tokio::test]
async fn retired_review_and_different_principal_cannot_commit_or_revoke() {
    let (_root, state, headers) = fixture().await;
    let response = request(
        &state,
        &headers,
        Method::POST,
        "/api/v1/views/approvals/review",
        json!({
            "machine": "studio", "module": "probe", "device": uuid::Uuid::new_v4(),
            "action": uuid::Uuid::new_v4(), "label": "Stale review",
        }),
    )
    .await;
    let review = json_body(response).await;
    let (receipt, _) = enroll(&state, &headers).await;
    let old_session = session(&state, &headers).unwrap();
    state.end_session(old_session.id());
    let token = state.issue_serve_session("other@example.test");
    let lease = state.session_grant(&token).unwrap();
    let mut other = headers.clone();
    other.insert(
        header::COOKIE,
        format!("orqella_session={token}").parse().unwrap(),
    );
    other.insert(
        "x-orqella-session-revision",
        shell::session_revision(&state, &lease).parse().unwrap(),
    );
    assert_eq!(
        request(
            &state,
            &other,
            Method::POST,
            "/api/v1/views/approvals/commit",
            json!({ "review": review["review"], "credential": ApprovalStore::new_credential() })
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(
            &state,
            &other,
            Method::POST,
            "/api/v1/views/approvals/revoke",
            json!(receipt)
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    let response = request(
        &state,
        &other,
        Method::GET,
        "/api/v1/views/approvals",
        Value::Null,
    )
    .await;
    assert_eq!(json_body(response).await["approvals"], json!([]));
    assert_eq!(state.approvals.as_ref().unwrap().list().unwrap().len(), 1);
}

#[tokio::test]
async fn failed_revocation_can_be_retried_through_the_authenticated_route() {
    let (_root, state, headers) = fixture().await;
    let (receipt, credential) = enroll(&state, &headers).await;
    let record = state
        .approvals
        .as_ref()
        .unwrap()
        .get(receipt)
        .unwrap()
        .unwrap();
    let live = state
        .approvals
        .as_ref()
        .unwrap()
        .renew(receipt, &credential, &record.scope)
        .unwrap()
        .unwrap();
    let path = state.paths.data_dir.join("scoped-approvals-v1.json");
    let retained = path.with_extension("retained");
    std::fs::rename(&path, &retained).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(
        request(
            &state,
            &headers,
            Method::POST,
            "/api/v1/views/approvals/revoke",
            json!(receipt)
        )
        .await
        .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!live.valid());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&retained, &path).unwrap();
    assert_eq!(
        request(
            &state,
            &headers,
            Method::POST,
            "/api/v1/views/approvals/revoke",
            json!(receipt)
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(
        state
            .approvals
            .as_ref()
            .unwrap()
            .renew(receipt, &credential, &record.scope)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn policy_changes_end_scoped_stream_generations_without_erasing_consent() {
    let (_root, state, headers) = fixture().await;
    let (receipt, credential) = enroll(&state, &headers).await;
    let record = state
        .approvals
        .as_ref()
        .unwrap()
        .get(receipt)
        .unwrap()
        .unwrap();
    let approval = state
        .approvals
        .as_ref()
        .unwrap()
        .renew(receipt, &credential, &record.scope)
        .unwrap()
        .unwrap();
    let lease = AccessLease::Scoped {
        id: uuid::Uuid::new_v4(),
        approval,
        home: None,
    };
    assert!(lease.valid());
    state
        .update_config(|config| config.server.dashboard = false)
        .unwrap();
    assert!(!lease.valid());
    tokio::time::timeout(Duration::from_secs(1), lease.revoked())
        .await
        .unwrap();
    state
        .update_config(|config| config.server.dashboard = true)
        .unwrap();
    let response = request(
        &state,
        &owner_headers(&state),
        Method::POST,
        "/__orqella/approvals/v1/renew",
        json!({ "receipt": receipt, "credential": credential }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
}
