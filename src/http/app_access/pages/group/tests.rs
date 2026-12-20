use super::*;
use crate::{fleet::FleetPeer, tailnet::TailnetManager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn value(response: Response) -> Value {
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn fleet_group_checks_installation_and_isolates_windows() {
    let root = tempfile::tempdir().unwrap();
    let (accept, client) = crate::http::tests::peer_wss::tls(root.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = Config {
        machine_id: "hub".into(),
        ..Default::default()
    };
    // Install the fixture after construction, without starting system Serve.
    cfg.tailnet.enabled = false;
    cfg.tailnet.fleet = true;
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), cfg)
        .await
        .unwrap();
    let mut state = Arc::try_unwrap(state).ok().unwrap();
    state.client = reqwest::Client::builder()
        .no_proxy()
        .tls_backend_preconfigured(client)
        .build()
        .unwrap();
    let state = Arc::new(state);
    state
        .update_config(|cfg| cfg.tailnet.enabled = true)
        .unwrap();
    *state.tailnet.write().unwrap() = Some(TailnetManager::fixture(
        state.config().tailnet.clone(),
        json!({"BackendState":"Running","Peer":{"peer":{"ID":"original","DNSName":"127.0.0.1.","Online":true}}}),
    ));
    let mut peer = FleetPeer {
        reserved: false,
        changed: false,
        node_id: "original".into(),
        machine_id: "studio".into(),
        name: "Studio".into(),
        dns_name: "127.0.0.1".into(),
        url: format!("https://{}", listener.local_addr().unwrap()),
        online: true,
        version: String::new(),
        latency_ms: 1,
        checked_at: String::new(),
        error: None,
    };
    state.set_fleet_peers(vec![peer.clone()]);
    let entry = Arc::new(Mutex::new(json!({
        "id":"sample","name":"Sample","version":"2.0","instances":{"navigation":1},
        "enabled":true,"has_page":true,"config":{},"config_schema":{"fields":[]},
        "instance_id":uuid::Uuid::new_v4(),"access_revision":uuid::Uuid::new_v4(),
        "grant_ids":{},"permissions":[],"granted_permissions":[],"pending_permissions":[],
        "resume_id":"a".repeat(64)
    })));
    let remote = entry.clone();
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = accept.accept(stream).await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert!(request.len() < 4096);
                request.push(stream.read_u8().await.unwrap());
            }
            let request = String::from_utf8(request).unwrap();
            let body = match request.split_whitespace().nth(1).unwrap() {
                "/api/v1/peer/launch-target/local" => json!({"machine_id":"studio"}),
                "/api/v1/peer/modules" => json!([remote.lock().unwrap().clone()]),
                path => panic!("unexpected discovery path {path}"),
            }
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
    });
    let request_as = |login: &str, mut body: Value| {
        let token = state.issue_serve_session(login);
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("orqella_session={token}").parse().unwrap(),
        );
        headers.insert(
            "x-orqella-session-revision",
            shell::session_revision(&state, &state.session_grant(&token).unwrap())
                .parse()
                .unwrap(),
        );
        body["machine"] = json!("hub");
        body["module"] = json!("sample");
        issue(
            State(state.clone()),
            headers,
            Json(serde_json::from_value(body).unwrap()),
        )
    };
    let access = |body| request_as("owner@example.test", body);
    // No local copy is required. Neither a label nor a guessed receipt suffices.
    let review = value(access(json!({"action":"review"})).await).await;
    let studio = &review["members"][0];
    assert_eq!(studio["node"], "studio");
    assert_eq!(
        access(json!({"action":"save","members":{"studio":"guess"}}))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let grant =
        value(access(json!({"action":"save","members":{"studio":studio["receipt"]}})).await).await;
    let other = "other@example.test";
    let directory = value(request_as(other, json!({"action":"review"})).await).await;
    assert_eq!(directory["groups"], json!([]));
    for action in ["restore", "delete", "save"] {
        let attempt = json!({"action":action,"group":grant["group"],"revision":grant["revision"],
            "members":grant["members"]});
        assert_eq!(
            request_as(other, attempt).await.status(),
            StatusCode::CONFLICT
        );
    }
    let renewed = value(
        request_as(
            "Owner@example.test",
            json!({"action":"restore",
        "group":grant["group"],"revision":grant["revision"]}),
        )
        .await,
    )
    .await;
    assert_eq!(renewed["origin"], grant["origin"]);
    let page_for = |grant: &Value| {
        state.app_access.lock().unwrap().pages.codes[grant["code"].as_str().unwrap()]
            .1
            .clone()
    };
    let first = page_for(&grant);
    let Scope::Group(group) = &first.scope else {
        panic!()
    };
    let roster = || {
        group.dispatch(
            &state,
            &first.owner,
            Request::builder()
                .uri("/api/v1/home-instances")
                .body(Body::empty())
                .unwrap(),
        )
    };
    peer.online = false;
    state.set_fleet_peers(vec![peer.clone()]);
    assert_eq!(
        value(roster().await).await["members"][0]["state"],
        "unavailable"
    );
    peer.online = true;
    state.set_fleet_peers(vec![peer]);
    let fixture = root.path().join("sample");
    std::fs::create_dir_all(&fixture).unwrap();
    std::fs::write(fixture.join("index.html"), "local").unwrap();
    std::fs::write(fixture.join("module.toml"),"schema=1\nid='sample'\nname='Sample'\nversion='1.0.0'\nentry='index.html'\n[instances]\nnavigation=1\n").unwrap();
    state.modules.install_from_path(&fixture).unwrap();
    assert_eq!(
        value(roster().await).await["members"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let hub = instances::member(&state, "sample", "local").await.unwrap();
    let expanded = value(
        access(
            json!({"action":"save","group":grant["group"],"revision":grant["revision"],
        "members":{"local":hub.receipt,"studio":studio["receipt"]}}),
        )
        .await,
    )
    .await;
    assert_eq!(expanded["origin"], grant["origin"]);
    assert!(!first.current(&state));
    assert_eq!(
        access(json!({"action":"restore","group":grant["group"],"revision":grant["revision"]}))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let page = page_for(&expanded);
    let Scope::Group(group) = &page.scope else {
        panic!()
    };
    let select = |node: &str, revision: &Value, previous: Option<&str>| {
        let mut builder = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/home-instances");
        if let Some(old) = previous {
            builder = builder.header("x-orqella-view", old);
        }
        group.dispatch(
            &state,
            &page.owner,
            builder
                .body(Body::from(
                    json!({"node":node,"revision":revision}).to_string(),
                ))
                .unwrap(),
        )
    };
    let local = json!(hub.revision);
    let a = value(select("local", &local, None).await).await;
    let b = value(select("local", &local, None).await).await;
    let a = a["view"].as_str().unwrap();
    let b = b["view"].as_str().unwrap();
    let old = group.selected(a, &page.owner).unwrap();
    let sibling = group.selected(b, &page.owner).unwrap();
    assert_ne!(old.owner.id(), sibling.owner.id());
    assert!(group.selected(a, &first.owner).is_none());
    assert_eq!(
        select("studio", &local, Some(a)).await.status(),
        StatusCode::CONFLICT
    );
    assert!(old.owner.valid());
    let next = value(select("studio", &studio["revision"], Some(a)).await).await;
    let current = group
        .selected(next["view"].as_str().unwrap(), &page.owner)
        .unwrap();
    assert_eq!(current.root(), "/n/studio/m/sample/");
    assert!(!old.owner.valid() && sibling.owner.valid());
    assert!(group.selected(a, &page.owner).is_none());
    entry.lock().unwrap()["instance_id"] = json!(uuid::Uuid::new_v4());
    assert_eq!(
        select("studio", &studio["revision"], Some(b))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    entry.lock().unwrap()["resume_id"] = json!("b".repeat(64));
    entry.lock().unwrap()["version"] = json!("3.0");
    let roster = value(
        group
            .dispatch(
                &state,
                &page.owner,
                Request::builder()
                    .uri("/api/v1/home-instances")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await,
    )
    .await;
    assert_eq!(roster["members"][0]["state"], "online");
    assert_eq!(
        roster["members"][1],
        json!({
            "node":"studio","name":"Studio","state":"unavailable","review_required":true
        })
    );
    let changed = instances::member(&state, "sample", "studio").await.unwrap();
    assert_eq!(
        select("studio", &json!(changed.revision), Some(b))
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert!(sibling.owner.valid());
    value(
        access(
            json!({"action":"delete","group":expanded["group"],"revision":expanded["revision"]}),
        )
        .await,
    )
    .await;
    assert!(!sibling.owner.valid() && !current.owner.valid());
    server.abort();
}
