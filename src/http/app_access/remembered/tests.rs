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
    enroll_destination(state, headers, json!({ "kind": "module", "id": "probe" })).await
}

async fn enroll_destination(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    destination: Value,
) -> (Receipt, String) {
    let response = request(
        state,
        headers,
        Method::POST,
        "/api/v1/views/approvals/review",
        json!({
            "machine": "studio", "destination": destination, "device": uuid::Uuid::new_v4(),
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

#[tokio::test]
async fn owner_identity_requires_current_independent_proof_and_matches_the_receipt() {
    let (_root, state, home) = fixture().await;
    let path = "/__orqella/approvals/v1/identity";
    let denied = request(&state, &home, Method::GET, path, Value::Null).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let headers = owner_headers(&state);
    let response = request(&state, &headers, Method::GET, path, Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let identity = json_body(response).await;
    let (receipt, _) = enroll(&state, &home).await;
    assert_eq!(
        identity,
        json!({ "machine": "studio", "installation": receipt.installation })
    );
    let mut unmarked = headers;
    unmarked.remove("x-orqella");
    assert_eq!(
        request(&state, &unmarked, Method::GET, path, Value::Null)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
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
async fn scoped_recovery_uses_the_original_principal_and_exact_authorized_module() {
    let (_root, state, home) = fixture().await;
    let (receipt, credential) = enroll(&state, &home).await;
    let response = request(
        &state,
        &owner_headers(&state),
        Method::POST,
        "/__orqella/approvals/v1/renew",
        json!({ "receipt": receipt, "credential": credential }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let scoped = page(&state, json_body(response).await).await;
    let modules = json_body(
        request(
            &state,
            &scoped,
            Method::GET,
            "/api/v1/nodes/local/modules",
            Value::Null,
        )
        .await,
    )
    .await;
    let body = json!({
        "target": { "node": "local", "machine": "studio", "module": "probe" },
        "expected": { "instance": modules[0]["instance_id"], "grants": modules[0]["grant_ids"] },
    });
    let path = "/api/v1/views/module/recovery";
    let home_response = request(&state, &home, Method::POST, path, body.clone()).await;
    assert_eq!(home_response.status(), StatusCode::OK);
    let home_binding = json_body(home_response).await;
    state.end_session(session(&state, &home).unwrap().id());
    let scoped_response = request(&state, &scoped, Method::POST, path, body.clone()).await;
    assert_eq!(scoped_response.status(), StatusCode::OK);
    assert_eq!(json_body(scoped_response).await, home_binding);
    let owner = json_body(
        request(
            &state,
            &scoped,
            Method::GET,
            "/api/v1/views/recovery",
            Value::Null,
        )
        .await,
    )
    .await;
    assert_eq!(owner["owner"], home_binding["owner"]);
    for target in [
        json!({ "node": "local", "machine": "other", "module": "probe" }),
        json!({ "node": "other", "machine": "studio", "module": "probe" }),
        json!({ "node": "local", "machine": "studio", "module": "other" }),
    ] {
        let mut changed = body.clone();
        changed["target"] = target;
        assert_ne!(
            request(&state, &scoped, Method::POST, path, changed)
                .await
                .status(),
            StatusCode::OK
        );
    }
    let mut stale = body;
    stale["expected"]["instance"] = json!(uuid::Uuid::new_v4());
    assert_ne!(
        request(&state, &scoped, Method::POST, path, stale)
            .await
            .status(),
        StatusCode::OK
    );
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
            "machine": "studio", "destination": { "kind": "module", "id": "probe" }, "device": uuid::Uuid::new_v4(),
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
            "machine": "studio", "destination": { "kind": "module", "id": "probe" }, "device": uuid::Uuid::new_v4(),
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
        card: None,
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

async fn board_fixture(root: &std::path::Path, state: &Arc<AppState>) {
    for id in ["weather", "lights", "extra"] {
        let path = root.join(id);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("card.html"), "<p>Remembered card</p>").unwrap();
        std::fs::write(path.join("module.toml"), format!(
            "schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"1.0.0\"\noverview = \"card.html\"\npermissions = [\"storage\"]\n"
        )).unwrap();
        state.modules.install_from_path(&path).unwrap();
    }
    save_board(state, 0, json!({"weather":true,"lights":true}), "Work").await;
}

async fn save_board(state: &Arc<AppState>, revision: u64, visible: Value, name: &str) {
    let response = dashboards::save_dashboards(State(state.clone()), Json(serde_json::from_value(json!({
        "revision": revision, "dashboards": [{ "id": "work", "name": name, "visible": visible }]
    })).unwrap())).await;
    assert_eq!(response.status(), StatusCode::OK);
}

async fn renew_record(state: &Arc<AppState>, receipt: Receipt, credential: &str) -> Response {
    request(
        state,
        &owner_headers(state),
        Method::POST,
        "/__orqella/approvals/v1/renew",
        json!({ "receipt": receipt, "credential": credential }),
    )
    .await
}

#[tokio::test]
async fn remembered_board_rebuilds_cards_after_restart_and_preserves_order_and_names() {
    let (root, state, headers) = fixture().await;
    board_fixture(root.path(), &state).await;
    let (receipt, credential) =
        enroll_destination(&state, &headers, json!({ "kind": "board", "id": "work" })).await;
    let config = (*state.config()).clone();
    drop(state);
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
        .await
        .unwrap();
    save_board(&state, 1, json!({"lights":true,"weather":true}), "Renamed").await;
    let response = renew_record(&state, receipt, &credential).await;
    assert_eq!(response.status(), StatusCode::OK);
    let grant = json_body(response).await;
    assert_eq!(grant["title"], "Renamed");
    let page_headers = page(&state, grant).await;
    let response = request(
        &state,
        &page_headers,
        Method::GET,
        "/api/v1/home-dashboard",
        Value::Null,
    )
    .await;
    let board = json_body(response).await;
    assert_eq!(board["cards"].as_array().unwrap().len(), 2);
    assert_eq!(board["name"], "Renamed");
    let response = request(
        &state,
        &page_headers,
        Method::GET,
        "/api/v1/nodes/local/modules",
        Value::Null,
    )
    .await;
    let modules = json_body(response).await;
    let card = modules
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "weather")
        .unwrap();
    assert_eq!(modules.as_array().unwrap().len(), 2);
    // Overview-only cards have the same recovery binding as Home, but only
    // while the card belongs to this reviewed board.
    assert_eq!(card["has_page"], false);
    let recovery_body = json!({
        "target": { "node": "local", "machine": "studio", "module": "weather" },
        "expected": { "instance": card["instance_id"], "grants": card["grant_ids"] },
    });
    let recovery_path = "/api/v1/views/module/recovery";
    let recovered = request(
        &state,
        &page_headers,
        Method::POST,
        recovery_path,
        recovery_body.clone(),
    )
    .await;
    assert_eq!(recovered.status(), StatusCode::OK);
    let recovered = json_body(recovered).await;
    assert!(recovered["binding"].as_str().is_some_and(|s| s.len() == 64));
    let mut outside = recovery_body.clone();
    outside["target"]["module"] = json!("probe");
    assert_ne!(
        request(&state, &page_headers, Method::POST, recovery_path, outside)
            .await
            .status(),
        StatusCode::OK
    );
    let response = request(
        &state,
        &page_headers,
        Method::POST,
        "/api/v1/nodes/local/modules/weather/rpc",
        json!({
            "method": "storage.set", "params": { "key": "draft", "value": "kept" },
            "instance_id": card["instance_id"], "grant_ids": card["grant_ids"],
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    save_board(
        &state,
        2,
        json!({"lights":true,"weather":true,"extra":true}),
        "Renamed",
    )
    .await;
    assert_ne!(
        request(
            &state,
            &page_headers,
            Method::GET,
            "/m/extra/overview",
            Value::Null
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        renew_record(&state, receipt, &credential).await.status(),
        StatusCode::FORBIDDEN
    );
    // Removing one card retires that live card without invalidating its sibling.
    save_board(&state, 3, json!({"lights":true,"weather":false}), "Renamed").await;
    assert_ne!(
        request(
            &state,
            &page_headers,
            Method::POST,
            recovery_path,
            recovery_body
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_ne!(
        request(
            &state,
            &page_headers,
            Method::GET,
            "/m/weather/overview",
            Value::Null
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(
            &state,
            &page_headers,
            Method::GET,
            "/m/lights/overview",
            Value::Null
        )
        .await
        .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn board_deletion_recreation_and_incomplete_remote_review_require_new_approval() {
    let (root, state, headers) = fixture().await;
    board_fixture(root.path(), &state).await;
    let (receipt, credential) =
        enroll_destination(&state, &headers, json!({ "kind": "board", "id": "work" })).await;
    let response = renew_record(&state, receipt, &credential).await;
    let page_headers = page(&state, json_body(response).await).await;
    let response = dashboards::save_dashboards(
        State(state.clone()),
        Json(
            serde_json::from_value(json!({
                "revision": 1, "dashboards": []
            }))
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_ne!(
        request(
            &state,
            &page_headers,
            Method::GET,
            "/api/v1/home-dashboard",
            Value::Null
        )
        .await
        .status(),
        StatusCode::OK
    );
    save_board(&state, 2, json!({"weather":true,"lights":true}), "Work").await;
    assert_eq!(
        renew_record(&state, receipt, &credential).await.status(),
        StatusCode::CONFLICT
    );
    // A new review creates the new board epoch; it cannot reactivate the old receipt.
    enroll_destination(&state, &headers, json!({ "kind": "board", "id": "work" })).await;
    assert_eq!(
        renew_record(&state, receipt, &credential).await.status(),
        StatusCode::FORBIDDEN
    );
    save_board(
        &state,
        3,
        json!({"weather":true,"server:remote":true}),
        "Work",
    )
    .await;
    let response = request(
        &state,
        &headers,
        Method::POST,
        "/api/v1/views/approvals/review",
        json!({
            "machine": "studio", "destination": { "kind": "board", "id": "work" },
            "device": uuid::Uuid::new_v4(), "action": uuid::Uuid::new_v4(), "label": "Remote board"
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(state.approvals.as_ref().unwrap().list().unwrap().len(), 2);
}

#[tokio::test]
async fn remembered_app_keeps_login_without_handoff_replay_and_retires_idle_streams() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_root, state, headers) = fixture().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = Router::new()
        .route(
            "/events",
            get(|| async {
                Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(stream::pending::<
                        std::result::Result<axum::body::Bytes, std::io::Error>,
                    >()))
                    .unwrap()
            }),
        )
        .fallback(move |headers: HeaderMap| {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                assert_eq!(headers[header::COOKIE], "login=retained");
                assert!(!headers.contains_key("x-orqella-bootstrap"));
                Json(json!({ "logged_in": true }))
            }
        });
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    state
        .update_config(|config| {
            config.proxy.push(crate::config::ProxyConfig {
                id: "editor".into(),
                title: "Editor".into(),
                base_url: upstream,
                host: Some("editor.orqella.localhost".into()),
                websocket: true,
                frame: false,
                rewrite_origin: false,
            })
        })
        .unwrap();
    let (receipt, credential) =
        enroll_destination(&state, &headers, json!({ "kind": "app", "id": "editor" })).await;
    state.end_session(session(&state, &headers).unwrap().id());
    let grant = json_body(renew_record(&state, receipt, &credential).await).await;
    let mut app_headers = HeaderMap::new();
    app_headers.insert(
        header::HOST,
        "editor.orqella.localhost:9477".parse().unwrap(),
    );
    let response = request(
        &state,
        &app_headers,
        Method::GET,
        &format!(
            "/p/editor/?__orqella_access={}",
            grant["code"].as_str().unwrap()
        ),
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
    app_headers.insert(
        header::COOKIE,
        format!("{cookie}; login=retained").parse().unwrap(),
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "Renewal and redemption must not replay upstream work"
    );
    let response = request(&state, &app_headers, Method::GET, "/p/editor/", Value::Null).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await["logged_in"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let response = request(
        &state,
        &app_headers,
        Method::GET,
        "/p/editor/events",
        Value::Null,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body();
    let record = state
        .approvals
        .as_ref()
        .unwrap()
        .get(receipt)
        .unwrap()
        .unwrap();
    let lease = state
        .approvals
        .as_ref()
        .unwrap()
        .renew(receipt, &credential, &record.scope)
        .unwrap()
        .unwrap();
    state
        .update_config(|config| config.proxy[0].base_url = "http://127.0.0.1:1".into())
        .unwrap();
    assert!(!lease.valid());
    let ended =
        tokio::time::timeout(Duration::from_secs(1), axum::body::to_bytes(body, 1024)).await;
    assert!(
        ended.is_ok(),
        "Changing the mount must terminate an idle app stream"
    );
    assert_eq!(
        renew_record(&state, receipt, &credential).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_ne!(
        request(&state, &app_headers, Method::GET, "/p/editor/", Value::Null)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
