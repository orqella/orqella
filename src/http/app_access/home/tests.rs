use super::*;

async fn body(res: Response) -> String {
    String::from_utf8(
        axum::body::to_bytes(res.into_body(), 32768)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

#[tokio::test]
async fn independent_app_is_scoped_to_the_native_grant_machine_and_verified_device() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let app = HomeApp {
        module: None,
        mount: "demo".into(),
        host: "app.example.ts.net".into(),
        machine_id: "studio".into(),
        app_host: "demo.orqella.localhost".into(),
        upstream: format!("http://{}", listener.local_addr().unwrap()),
    };
    let upstream = Router::new().fallback(|headers: HeaderMap, uri: Uri| async move {
        assert_eq!(headers[header::COOKIE], "login=fixture");
        assert!(!headers.contains_key("tailscale-user-login"));
        assert!(!headers.contains_key("tailscale-app-capabilities"));
        assert!(!headers.contains_key("x-orqella-home"));
        assert_eq!(uri, "/api/v1/info");
        (
            [
                (
                    header::SET_COOKIE,
                    "__Host-orqella_home=fake; Path=/; Secure",
                ),
                (
                    header::SET_COOKIE,
                    "shared=bad; Domain=example.ts.net; Secure",
                ),
            ],
            "upstream only",
        )
    });
    let task = tokio::spawn(axum::serve(listener, upstream).into_future());
    let mut config = Config {
        machine_id: app.machine_id.clone(),
        ..Config::default()
    };
    config.proxy.push(crate::config::ProxyConfig {
        id: app.mount.clone(),
        title: "Demo".into(),
        base_url: app.upstream.clone(),
        host: Some(app.app_host.clone()),
        websocket: true,
        frame: false,
        rewrite_origin: true,
    });
    config.tailnet.home_apps.push(app.clone());
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), config)
        .await
        .unwrap();
    state.set_tailnet_endpoints(Some("studio.example.ts.net"), None);
    assert!(route(&state, "demo", &app.app_host).is_none());
    state.update_config(|c| c.tailnet.enabled = true).unwrap();
    assert_eq!(route(&state, "demo", &app.app_host), Some(app.clone()));
    state.set_tailnet_endpoints(Some(&app.host), None);
    assert!(route(&state, "demo", &app.app_host).is_none());
    state.set_tailnet_endpoints(Some("studio.example.ts.net"), None);
    state
        .update_config(|c| c.proxy[0].base_url.push_str("/new"))
        .unwrap();
    assert!(route(&state, "demo", &app.app_host).is_none());
    state
        .update_config(|c| c.proxy[0].base_url = app.upstream.clone())
        .unwrap();
    assert!(route(&state, "demo", "wrong.orqella.localhost").is_none());
    let identity = TailnetIdentity {
        node_id: "phone".into(),
        login_name: "owner@example.test".into(),
        machine_authorized: true,
        ..Default::default()
    };
    let session = state.issue_session(None);
    let session_id = state.session_grant(&session).unwrap().id();
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        format!("orqella_session={session}").parse().unwrap(),
    );
    let issued = issue(
        State(state.clone()),
        headers,
        Json(Launch {
            #[cfg(feature = "private-route")]
            private_target: None,
            mount: app.mount.clone(),
            node: "local".into(),
            host: app.app_host.clone(),
            handoff: false,
        }),
    )
    .await;
    let grant: Value = serde_json::from_str(&body(issued).await).unwrap();
    let redemption = Request::get(format!(
        "/p/demo/?{CODE}={}",
        grant["code"].as_str().unwrap()
    ))
    .header(header::HOST, &app.app_host)
    .header("x-forwarded-proto", "https")
    .header("tailscale-user-login", &identity.login_name)
    .body(Body::empty())
    .unwrap();
    let res = check(&state, &redemption, "demo", None).err().unwrap();
    assert_eq!(res.headers()["x-orqella-home"], "direct-v1");
    let key = res.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1;
    let manage = |action| manage_verified(&state, app.clone(), &identity, key, action);
    let get = |path: &str, cookie: &str| {
        Request::get(path)
            .header(header::HOST, &app.host)
            .header(header::COOKIE, cookie)
            .header("tailscale-user-login", "owner@example.test")
            .header("tailscale-app-capabilities", "private")
            .header("x-orqella-home", "pair")
            .body(Body::empty())
            .unwrap()
    };
    // A host or user header alone never verifies a caller.
    assert!(reserved(&state, &get("/", "")));
    assert_eq!(serve(state.clone(), get("/", "")).await.status(), 403);
    let mut unexpected = get("/__orqella_home_service/demo/__orqella/session", "");
    unexpected
        .headers_mut()
        .insert(header::HOST, "studio.example.ts.net".parse().unwrap());
    assert!(reserved(&state, &unexpected));
    assert_eq!(serve(state.clone(), unexpected).await.status(), 403);
    let send = |request| serve_verified(state.clone(), app.clone(), identity.clone(), request);
    let pair = |code: &str| {
        Request::post(format!("{ROOT}pair"))
            .header(header::ORIGIN, "https://app.example.ts.net")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(format!("code={code}")))
            .unwrap()
    };
    let first: Value = serde_json::from_str(&body(manage("pair")).await).unwrap();
    assert_eq!(first["url"], "https://app.example.ts.net/__orqella_home/");
    let slot = (app.host.clone(), identity.node_id.clone());
    state
        .app_access
        .lock()
        .unwrap()
        .homes
        .get_mut(&slot)
        .unwrap()
        .until = Instant::now();
    assert_eq!(
        send(pair(first["code"].as_str().unwrap())).await.status(),
        403
    );
    let first: Value = serde_json::from_str(&body(manage("pair")).await).unwrap();
    for _ in 0..5 {
        assert_eq!(send(pair("bad")).await.status(), 403);
    }
    assert_eq!(
        send(pair(first["code"].as_str().unwrap())).await.status(),
        403
    );
    let new: Value = serde_json::from_str(&body(manage("pair")).await).unwrap();
    let code = new["code"].as_str().unwrap();
    let mut other = identity.clone();
    other.node_id = "other".into();
    assert_eq!(
        serve_verified(state.clone(), app.clone(), other.clone(), pair(code))
            .await
            .status(),
        403
    );
    let mut wrong_user = identity.clone();
    wrong_user.login_name = "other@example.test".into();
    assert_eq!(
        serve_verified(state.clone(), app.clone(), wrong_user, pair(code))
            .await
            .status(),
        403
    );
    let mut no_origin = pair(code);
    no_origin.headers_mut().remove(header::ORIGIN);
    assert_eq!(send(no_origin).await.status(), 403);
    let manifest = body(send(get("/__orqella_home/manifest.webmanifest", "")).await).await;
    assert!(!manifest.contains(key) && !manifest.contains(code) && !manifest.contains(&session));
    assert_eq!(
        serde_json::from_str::<Value>(&manifest).unwrap()["start_url"],
        "/__orqella_home/launch"
    );
    let accepted = send(pair(code)).await;
    assert_eq!(accepted.status(), 303);
    let issued = accepted.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(issued.contains("; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age="));
    assert_eq!(send(pair(code)).await.status(), 403);
    let cookie = format!(
        "{}; login=fixture; orqella_session=never; orqella_app_access=never",
        issued.split(';').next().unwrap()
    );
    let fetch = || get("/api/v1/info", &cookie);
    assert_eq!(
        serve_verified(state.clone(), app.clone(), other, fetch())
            .await
            .status(),
        403
    );
    let mut cross = fetch();
    cross.headers_mut().insert(
        header::ORIGIN,
        "https://other.example.ts.net".parse().unwrap(),
    );
    assert_eq!(send(cross).await.status(), 403);
    for path in [
        "/foo/%2e%2e/secret",
        "/%5Cpath",
        "/x%00",
        "/%2Fhost",
        "/%5F_orqella_home/launch",
    ] {
        assert_eq!(send(get(path, &cookie)).await.status(), 403);
    }
    assert_eq!(
        send(get("/?__orqella_access=check", &cookie))
            .await
            .status(),
        403
    );
    let result = send(fetch()).await;
    assert!(!result.headers().contains_key(header::SET_COOKIE));
    assert_eq!(body(result).await, "upstream only");
    let blocked = send(fetch()).await;
    assert_eq!(manage("stop").status(), 200);
    assert_eq!(send(fetch()).await.status(), 403);
    assert!(body(blocked).await.is_empty());
    let new: Value = serde_json::from_str(&body(manage("pair")).await).unwrap();
    assert_eq!(
        send(pair(new["code"].as_str().unwrap())).await.status(),
        303
    );
    assert_eq!(send(fetch()).await.status(), 403);
    state
        .update_config(|c| c.machine_id = "other".into())
        .unwrap();
    assert!(route(&state, "demo", &app.app_host).is_none());
    state
        .update_config(|c| c.machine_id = app.machine_id.clone())
        .unwrap();
    assert_eq!(send(get(ROOT, "")).await.status(), 403);
    assert_eq!(manage("pair").status(), 200);
    assert_eq!(send(get(ROOT, "")).await.status(), 200);
    state.end_session(session_id);
    assert_eq!(send(get(ROOT, "")).await.status(), 403);
    assert_eq!(manage("pair").status(), 403);
    task.abort();
}
