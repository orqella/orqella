use super::*;

#[tokio::test]
async fn editor_login_needs_a_live_grant_and_the_same_reviewed_sign_in() {
    let root = tempfile::tempdir().unwrap();
    let app = ProxyConfig {
        id: "opencode".into(),
        title: "OpenCode".into(),
        base_url: "http://127.0.0.1:49374".into(),
        host: Some("opencode.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    };
    let state = AppState::new(
        Paths::from_root(root.path()).unwrap(),
        Config {
            machine_id: "studio".into(),
            proxy: vec![app.clone()],
            ..Config::default()
        },
    )
    .await
    .unwrap();
    let origin = format!("http://oq-{}.localhost:39747", random());
    let binding = app_binding(&state, &app);
    let native = TailnetIdentity {
        node_id: "embedded".into(),
        login_name: "owner@example.test".into(),
        machine_authorized: true,
        ..Default::default()
    };
    let owner = "1".repeat(64);
    let key = "2".repeat(64);
    let pair = "opencode_session_49374=reviewed";
    let register = |replace: bool, who: &str, key: &str, login: &str| {
        let token = random();
        let session = state.issue_serve_session(who);
        let parent = state.session_grant(&session).unwrap().id();
        state.app_access.lock().unwrap().cookies.insert(
            token.clone(),
            Grant {
                target: Target {
                    #[cfg(feature = "private-route")]
                    checked: None,
                    host: app.host.clone().unwrap(),
                    mount: app.id.clone(),
                    node: "local".into(),
                },
                binding: Some(binding.clone()),
                session,
                machine: "studio".into(),
                destination: None,
                handoff: None,
                confirmed: true,
            },
        );
        let request = Request::post("/")
            .header(header::COOKIE, format!("{COOKIE}={token}"))
            .header("x-orqella-login", "opencode-v1")
            .body(Body::empty())
            .unwrap();
        manage(
            &state,
            &native,
            request,
            "register",
            Registration {
                origin: origin.clone(),
                owner: owner.clone(),
                key: key.into(),
                binding: binding.clone(),
                device: String::new(),
                proof: String::new(),
                relay: "3".repeat(64),
                cookies: vec![login.into(), "other=ignored".into()],
                replace,
            },
        )
        .unwrap();
        let access = state.app_access.lock().unwrap();
        let link = &access.links[&origin];
        let mut headers = HeaderMap::new();
        link.jar.apply("/", &mut headers);
        (
            parent,
            link.resolve(&state, &access).unwrap().lease,
            headers,
        )
    };
    let who = native.login_name.as_str();
    let (parent, first, _) = register(true, who, &key, pair);
    let (_, next, _) = register(false, who, &key, "opencode_session_49374=changed");
    assert_eq!(first.id(), next.id());
    state.end_session(parent);
    assert!(!next.valid(), "renewal must not extend the original lease");
    for (principal, browser, candidate) in [
        ("someone@example.test", key.clone(), pair),
        (who, "4".repeat(64), pair),
        (who, key.clone(), "opencode_session_49374=changed"),
    ] {
        // Simulate a cold hub with no active registration or grant.
        *state.app_access.lock().unwrap() = Access::default();
        let (parent, _, headers) = register(false, principal, &browser, candidate);
        assert!(headers.is_empty());
        state.end_session(parent);
    }
    let (parent, renewed, headers) = register(false, who, &key, pair);
    assert_eq!(headers[header::COOKIE], pair);
    let logout = (
        [(header::SET_COOKIE, "opencode_session_49374=; Max-Age=0")],
        "",
    )
        .into_response();
    login::observe(&state, &origin, &renewed, &logout).unwrap();
    state.end_session(parent);
    assert!(register(false, who, &key, pair).2.is_empty());
    let (parent, _, _) = register(true, who, &key, pair);
    assert!(login::observe(&state, &origin, &renewed, &logout).is_none());
    state.end_session(parent);
    let (parent, renewed, headers) = register(false, who, &key, pair);
    assert_eq!(headers[header::COOKIE], pair);
    login::observe(
        &state,
        &origin,
        &renewed,
        &StatusCode::UNAUTHORIZED.into_response(),
    )
    .unwrap();
    state.end_session(parent);
    assert!(register(false, who, &key, pair).2.is_empty());
}

#[tokio::test]
async fn proof_owner_parent_and_live_replacement() {
    let root = tempfile::tempdir().unwrap();
    let app = ProxyConfig {
        id: "feed".into(),
        title: "Reader".into(),
        base_url: "http://127.0.0.1:9001".into(),
        host: Some("reader.orqella.localhost".into()),
        websocket: true,
        frame: false,
        rewrite_origin: false,
    };
    let cfg = Config {
        machine_id: "studio".into(),
        proxy: vec![app.clone()],
        ..Config::default()
    };
    let state = AppState::new(Paths::from_root(root.path()).unwrap(), cfg)
        .await
        .unwrap();
    let session = state.issue_session(None);
    let parent = state.session_grant(&session).unwrap().id();
    let binding = app_binding(&state, &app);
    let native = TailnetIdentity {
        node_id: "embedded".into(),
        login_name: "owner@example.test".into(),
        machine_authorized: true,
        ..Default::default()
    };
    let system = TailnetIdentity {
        node_id: "system".into(),
        login_name: native.login_name.clone(),
        machine_authorized: true,
        ..Default::default()
    };
    let origin = format!("http://oq-{}.localhost:39747", random());
    let token = random();
    let owner = "a".repeat(64);
    let relay = "b".repeat(64);
    let proof = random();
    let grant = Grant {
        target: Target {
            #[cfg(feature = "private-route")]
            checked: None,
            host: app.host.clone().unwrap(),
            mount: app.id.clone(),
            node: "local".into(),
        },
        binding: Some(binding.clone()),
        session,
        machine: "studio".into(),
        destination: None,
        handoff: None,
        confirmed: true,
    };
    state
        .app_access
        .lock()
        .unwrap()
        .cookies
        .insert(token.clone(), grant);
    let issue_proof = || {
        state.app_access.lock().unwrap().devices.insert(
            proof.clone(),
            DeviceProof {
                device: device(&system),
                login: system.login_name.clone(),
                until: Instant::now() + TTL,
            },
        );
    };
    let register = |op: &str, manager: &str, key: &str, replace: bool| {
        let request = Request::post("/")
            .header(header::COOKIE, format!("{COOKIE}={token}"))
            .body(Body::empty())
            .unwrap();
        manage(
            &state,
            &native,
            request,
            op,
            Registration {
                origin: origin.clone(),
                owner: manager.into(),
                key: key.into(),
                binding: binding.clone(),
                device: device(&system),
                proof: proof.clone(),
                relay: relay.clone(),
                cookies: vec![],
                replace,
            },
        )
    };
    let current = || {
        let access = state.app_access.lock().unwrap();
        access.links.get(&origin)?.resolve(&state, &access)
    };
    let key = "c".repeat(64);
    issue_proof();
    assert!(register("register", &owner, &key, true).is_some());
    assert!(register("register", &owner, &key, false).is_none());
    let first = current().unwrap();
    {
        let access = state.app_access.lock().unwrap();
        let link = &access.links[&origin];
        let mut headers = HeaderMap::new();
        assert!(link.permits(&system, &headers));
        assert!(!link.permits(&native, &headers));
        headers.insert(RELAY, relay.parse().unwrap());
        assert!(!link.permits(&system, &headers));
        assert!(link.permits(&native, &headers));
        let mut other = native.clone();
        other.login_name = "other@example.test".into();
        assert!(!link.permits(&other, &headers));
    }
    issue_proof();
    assert!(register("register", &owner, &key, false).is_some());
    assert_eq!(first.assets, current().unwrap().assets);
    assert!(first.lease.valid());
    assert!(register("stop", &relay, &key, false).is_none());
    issue_proof();
    assert!(register("register", &owner, &relay, false).is_none());
    issue_proof();
    assert!(register("register", &owner, &relay, true).is_some());
    assert!(!first.lease.valid());
    let second = current().unwrap();
    assert_ne!(first.assets, second.assets);
    assert!(register("stop", &owner, &relay, false).is_some());
    assert!(!second.lease.valid());
    issue_proof();
    assert!(register("register", &owner, &key, true).is_some());
    let third = current().unwrap();
    state.end_session(parent);
    assert!(!third.lease.valid());
    assert!(current().is_none());
    issue_proof();
    assert!(register("register", &owner, &key, true).is_none());
}
