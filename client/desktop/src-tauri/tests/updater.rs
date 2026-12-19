//! Exercise the real updater's download verification, without installing anything.
#![cfg(target_os = "linux")]

use axum::{Json, Router, body::Bytes, routing::get};
use serde_json::{Value, json};
use tauri::test::{mock_builder, mock_context, noop_assets};
use tauri_plugin_updater::UpdaterExt;

#[tokio::test]
#[ignore = "run via tests/desktop-updater.sh with a disposable Minisign 2 publisher"]
async fn slh_dsa_download_binds_installer_and_version() {
    let payload = Bytes::from(std::fs::read(std::env::var_os("TEST_INSTALLER").unwrap()).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let signature = std::env::var("TEST_SIGNATURE").unwrap();
    let mut config: Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
    let version = config["version"].as_str().unwrap().to_owned();
    let manifest = json!({
        "version": version,
        "platforms": { "linux-x86_64-deb": {
            "url": format!("{origin}/installer"),
            "signature": signature,
        }}
    });
    let data = payload.clone();
    let routes = Router::new()
        .route("/latest.json", get(async move || Json(manifest.clone())))
        .route("/installer", get(async move || data.clone()))
        .route("/changed", get(async || "changed"));
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let mut context = mock_context(noop_assets());
    let settings = &mut config["plugins"]["updater"];
    assert_eq!(settings["requireSignedVersion"], true);
    assert_eq!(settings["allowDowngrades"], false);
    settings["pubkey"] = json!(std::env::var("TEST_PUBLISHER").unwrap());
    settings["endpoints"] = json!([format!("{origin}/latest.json")]);
    settings["dangerousInsecureTransportProtocol"] = json!(true); // loopback fixture
    context
        .config_mut()
        .plugins
        .0
        .insert("updater".into(), settings.clone());
    let app = mock_builder()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .build(context)
        .unwrap();
    let mut update = app
        .updater_builder()
        .target("linux-x86_64-deb")
        .no_proxy()
        .build()
        .unwrap()
        .check()
        .await
        .unwrap()
        .unwrap();
    let bytes = update.download(|_, _| {}, || {}).await.unwrap();
    assert!(bytes == payload);
    update.version = "99.0.0".into();
    assert!(matches!(
        update.download(|_, _| {}, || {}).await,
        Err(tauri_plugin_updater::Error::SignedVersionMismatch { .. })
    ));
    update.version = version;
    update.download_url = format!("{origin}/changed").parse().unwrap();
    assert!(update.download(|_, _| {}, || {}).await.is_err());
    server.abort();
}
