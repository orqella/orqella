use super::*;
use std::os::unix::fs::PermissionsExt;

struct Environment(Option<std::ffi::OsString>);
impl Drop for Environment {
    fn drop(&mut self) {
        unsafe {
            match self.0.take() {
                Some(value) => std::env::set_var("ORQELLA_TAILSCALE_BIN", value),
                None => std::env::remove_var("ORQELLA_TAILSCALE_BIN"),
            }
        }
    }
}

#[tokio::test]
async fn serve_renewal_rechecks_the_original_node_and_login_without_home() {
    let harness = Harness::new().await;
    enable_tailnet_session(&harness);
    harness
        .state
        .update_config(|config| config.tailnet.browser_users.clear())
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    write_module(&root.path().join("module"));
    harness
        .state
        .modules
        .install_from_path(&root.path().join("module"))
        .unwrap();
    let identity = root.path().join("identity");
    let write_identity = |node: &str, login: &str| {
        std::fs::write(
            &identity,
            json!({
                "Node": { "StableID": node, "Name": "browser.tailnet-name.ts.net.",
                    "Addresses": ["100.64.0.9/32"], "MachineAuthorized": true },
                "UserProfile": { "ID": 42, "LoginName": login, "DisplayName": "Browser User" }
            })
            .to_string(),
        )
        .unwrap();
    };
    write_identity("n-browser", "user@example.com");
    let binary = root.path().join("tailscale");
    std::fs::write(
        &binary,
        r#"#!/bin/sh
[ "$1" = "whois" ] && [ "$3" = "100.64.0.9" ] || exit 1
cat "$(dirname "$0")/identity"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _lock = TAILSCALE_BIN_LOCK.lock().await;
    let _restore = Environment(std::env::var_os("ORQELLA_TAILSCALE_BIN"));
    unsafe {
        std::env::set_var("ORQELLA_TAILSCALE_BIN", &binary);
    }
    let mut headers = tailnet_headers(&harness);
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    headers.insert("tailscale-user-login", "user@example.com".parse().unwrap());
    headers.insert("x-forwarded-for", "100.64.0.9".parse().unwrap());
    headers.insert("x-orqella", "1".parse().unwrap());
    headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let response = harness
        .request(
            Method::POST,
            "/__orqella/tailnet-session",
            headers.clone(),
            Some(Body::from("{}")),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let response = harness
        .request(Method::GET, "/__orqella/session", headers.clone(), None)
        .await;
    let session = body_json(response).await;
    headers.insert(
        "x-orqella-session-revision",
        session["session_revision"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    );
    let review = json!({
        "machine": harness.state.config().machine_id,
        "destination": { "kind": "module", "id": "test.http" },
        "device": uuid::Uuid::new_v4(), "action": uuid::Uuid::new_v4(), "label": "Remembered browser"
    });
    let response = harness
        .request(
            Method::POST,
            "/api/v1/views/approvals/review",
            headers.clone(),
            Some(Body::from(review.to_string())),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{}",
        body_text(response).await
    );
    let review = body_json(response).await;
    let credential = orqella::approvals::ApprovalStore::new_credential();
    let commit = json!({ "review": review["review"], "credential": credential });
    let response = harness
        .request(
            Method::POST,
            "/api/v1/views/approvals/commit",
            headers.clone(),
            Some(Body::from(commit.to_string())),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let receipt = body_json(response).await["receipt"].clone();
    let renewal = json!({ "receipt": receipt, "credential": credential }).to_string();
    headers.remove(header::COOKIE);
    headers.remove("x-orqella-session-revision");
    let identity = harness
        .request(
            Method::GET,
            "/__orqella/approvals/v1/identity",
            headers.clone(),
            None,
        )
        .await;
    assert_eq!(identity.status(), StatusCode::OK);
    assert_eq!(
        body_json(identity).await,
        json!({ "machine": harness.state.config().machine_id, "installation": receipt["installation"] })
    );
    let response = harness
        .request(
            Method::POST,
            "/__orqella/approvals/v1/renew",
            headers.clone(),
            Some(Body::from(renewal.clone())),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let grant = body_json(response).await;
    let host = url::Url::parse(grant["origin"].as_str().unwrap())
        .unwrap()
        .host_str()
        .unwrap()
        .to_owned();
    let mut page = headers.clone();
    page.insert("x-orqella-page-host", host.parse().unwrap());
    let response = harness
        .request(
            Method::GET,
            &format!("/?__orqella_access={}", grant["code"].as_str().unwrap()),
            page.clone(),
            None,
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
    page.insert(header::COOKIE, cookie.parse().unwrap());
    assert_eq!(
        harness
            .request(Method::GET, "/m/test.http/", page.clone(), None)
            .await
            .status(),
        StatusCode::OK
    );

    write_identity("n-replacement", "user@example.com");
    assert_eq!(
        harness
            .request(
                Method::POST,
                "/__orqella/approvals/v1/renew",
                headers.clone(),
                Some(Body::from(renewal.clone()))
            )
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_ne!(
        harness
            .request(Method::GET, "/m/test.http/", page.clone(), None)
            .await
            .status(),
        StatusCode::OK
    );
    write_identity("n-browser", "other@example.com");
    headers.insert("tailscale-user-login", "other@example.com".parse().unwrap());
    assert_eq!(
        harness
            .request(
                Method::POST,
                "/__orqella/approvals/v1/renew",
                headers.clone(),
                Some(Body::from(renewal.clone()))
            )
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    write_identity("n-browser", "user@example.com");
    headers.insert("tailscale-user-login", "user@example.com".parse().unwrap());
    harness
        .state
        .update_config(|config| config.tailnet.browser_control = false)
        .unwrap();
    assert_eq!(
        harness
            .request(
                Method::GET,
                "/__orqella/approvals/v1/identity",
                headers.clone(),
                None
            )
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        harness
            .request(
                Method::POST,
                "/__orqella/approvals/v1/renew",
                headers.clone(),
                Some(Body::from(renewal.clone()))
            )
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_ne!(
        harness
            .request(Method::GET, "/m/test.http/", page.clone(), None)
            .await
            .status(),
        StatusCode::OK
    );
    harness
        .state
        .update_config(|config| config.tailnet.browser_control = true)
        .unwrap();
    assert_eq!(
        harness
            .request(
                Method::POST,
                "/__orqella/approvals/v1/renew",
                headers,
                Some(Body::from(renewal))
            )
            .await
            .status(),
        StatusCode::OK
    );
    assert_ne!(
        harness
            .request(Method::GET, "/m/test.http/", page, None)
            .await
            .status(),
        StatusCode::OK,
        "Restoring policy must not revive an old page"
    );
}
